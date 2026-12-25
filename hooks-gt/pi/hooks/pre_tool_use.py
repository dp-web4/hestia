#!/usr/bin/env python3
# hestia-gt-sha256: 10af317054cae3f26a127174d0bb7a1409dc244a817d0b3fd5b91b3208344fd3  (published ground truth; manifest: hooks-gt)
"""Hestia PreToolUse gate for Pi (earendil-works/pi coding agent): the certified shim.

This file is `plugins/_template/shim_template.py` with this harness's data and adapters. It
translates the PreToolUse event the Pi bridge extension (`hooks/index.ts`) hands it into a
GateEvent in the lineage vocabulary the law is written in, asks the common gate
(`$HESTIA_HOME/shared/hestia_single_gate.py`) to decide inside the deadline this harness's real
registration allows, and renders the verdict. Every law-bearing step is the common gate's.

HARNESS FACTS (data below, not code), read from Pi's source at earendil-works/pi a187d38
(packages/coding-agent/src/core/agent-session.ts `_beforeToolCall`, core/extensions/runner.ts
`emitToolCall`, packages/agent/src/agent-loop.ts `prepareToolCall`, core/tools/*.ts schemas):
  - Pi has NO command-hook engine. Its interception point is an in-process extension handler,
    `pi.on("tool_call")`, which may return `{block: true, reason}`. A handler that throws blocks
    the call too (agent-loop.ts turns the error into the tool's error result; the tool never
    runs). So Pi itself is fail-CLOSED at the extension boundary.
  - `hooks/index.ts` is that extension. It is the only Pi-side code: it reads the registration
    `hooks.json` beside it (the nested `hooks.<Event>[].hooks[].command` layout every other JSON
    harness uses, so `harness_bound` and the deploy readers read it unchanged), runs each
    PreToolUse command with this event on stdin, kills it at the registered timeout, and lets the
    call run ONLY on exit 0 with a stdout `{"decision": "allow"}`. Anything else blocks.
  - the event is the bridge's rendering of Pi's: `tool_name` (Pi's own: bash, read, write, edit,
    ls, find, grep, mcp__<server>__<tool>, an extension's tool), `tool_input` (Pi's arguments,
    after Pi's schema validation), `cwd` (the session's ctx.cwd, where every built-in resolves a
    relative path and runs bash), `session_id`, `tool_call_id`, `parent_tool_call_id` (set for a
    call another tool made, e.g. a codemode script) and `tool_use_id` (`pi:<session>:<call>`; a
    provider's call id alone is not unique across sessions).
  - built-in argument keys (core/tools/*.ts): read/write/edit `path` (+ `content`; edit
    `edits[{oldText,newText}]`), bash `command`, ls/find/grep `path` OPTIONAL with the session cwd
    as the default, find `pattern` a glob RELATIVE TO `path`, grep `pattern` a regex over contents
    and `glob` a name filter inside `path`. Every path goes through Pi's `normalizePath`, which
    expands `~` and accepts a `file://` URL as a local path.

HARNESS-DIFFERENCE: read_harness_event - fd 1 is the verdict channel the bridge parses, so sys.stdout is rebound to stderr before anything else runs; then one JSON object on stdin.
HARNESS-DIFFERENCE: to_event - Pi's tool vocabulary (bash, read, write, edit, ls, find, grep) becomes the lineage vocabulary; read/write/edit `path` is `file_path`, edit's `edits[{oldText,newText}]` is spelled `old_string`/`new_string`; an omitted ls/find/grep `path` is written out as Pi's own default, the session cwd; find's `pattern` is joined to its `path`, the directory Pi walks it from; a `file://` path is the local path Pi's normalizePath makes of it; MCP and extension tools keep their names.
HARNESS-DIFFERENCE: emit - EVERY verdict is exit 0 with one stdout JSON object carrying `decision` (allow included); the bridge treats any other exit or output as a block, so exit 2 (the template's emergency channel) blocks here too.
"""
from __future__ import annotations

import time

_START = time.monotonic()   # the harness's clock started when it spawned this process

import importlib.util  # noqa: E402
import json  # noqa: E402
import os  # noqa: E402
import sys  # noqa: E402

SHIM_CERTIFICATION_SCHEMA = "hestia-shim-cert/v1"
CERTIFICATION_CRITERIA = "PRD_SHIM_CERTIFICATION.md@2026-10-04"
REQUIRED_GATE_API = "decide/2"


# 0. CONFIGURATION BOOTSTRAP. Copy byte-for-byte.
# The projection `$HESTIA_HOME/seats/<member>.env` is this seat's ONLY configuration source
# (PRD_CONFIG_FROM_VAULT; #944). HESTIA_HOME is the one launcher-supplied locator and has no
# default anywhere. Every projected key is exported over the launcher's environment except
# HESTIA_ROLE (launch context, never config) and HESTIA_ROLE_PERMITTED (its bound, kept aside
# unjudged for the common gate, which owns the verdict: #1084). Import never fails; `main`
# refuses on the recorded outcome before it reads the harness event.
def _load_projection(member: str):
    global _ROLE_PERMITTED
    # THE ROLLOUT IS THE VAULT'S (C5: no enforcement posture selectable by the environment a seat
    # runs in). A launcher-supplied HESTIA_GATE_MODE is dropped; only this seat's projection
    # (`<SEAT_TOKEN>__HESTIA_GATE_MODE`) may set it, and with none the gate enforces.
    os.environ.pop("HESTIA_GATE_MODE", None)
    home = os.environ.get("HESTIA_HOME")
    if not home:
        return ("config.unbacked", "HESTIA_HOME is not set; the launcher must supply the "
                "bootstrap locator (there is no default, by design)")
    path = os.path.join(home, "seats", member + ".env")
    try:
        with open(path, "rb") as fh:
            raw = fh.read()
    except OSError as exc:
        return ("config.unbacked", f"no rendered projection for {member} at {path} ({exc}); "
                "populate this seat's config in the vault (Govern -> Runtime config)")
    import hashlib
    import re as _re
    pairs = []
    for line in raw.decode("utf-8", "replace").split("\n"):
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        if not _re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key):
            return ("config.unbacked", f"projection {path} carries an unusable key {key!r}")
        pairs.append((key, value))
    # OWNERSHIP RIDES ON EVERY LINE (design A). A per-seat line is `TOKEN__KEY`; shared lines
    # are plain. This seat strips ITS token and exports the bare key; a line carrying any other
    # seat's token is a miswire, not a value -- it cannot be consumed here, whatever it says.
    token = "".join(ch.upper() if ch.isalnum() else "_" for ch in member)
    projected = {}
    for key, value in pairs:
        if "__" in key:
            prefix, bare = key.split("__", 1)
            if prefix != token:
                return ("config.miswired", f"projection {path} carries a line for seat token "
                        f"{prefix!r}, but this seat is {token!r} ({member}); a line cannot be "
                        "consumed by a seat it was not rendered for")
            key = bare
        projected[key] = value
    if "HESTIA_HOME" in projected and os.path.realpath(projected["HESTIA_HOME"]) != os.path.realpath(home):
        return ("config.miswired", f"the launcher supplied HESTIA_HOME={home!r} but the vault "
                f"projection says {projected['HESTIA_HOME']!r}; this seat is running against a "
                "home the authority does not name")
    if projected.get("HESTIA_PLUGIN_ID", member) != member:
        return ("config.miswired", f"projection {path} says HESTIA_PLUGIN_ID="
                f"{projected['HESTIA_PLUGIN_ID']!r} but this seat is {member!r}")
    _ROLE_PERMITTED = projected.get("HESTIA_ROLE_PERMITTED", "")
    for key, value in projected.items():
        if key in ("HESTIA_ROLE", "HESTIA_ROLE_PERMITTED"):
            continue
        os.environ[key] = value
    os.environ["HESTIA_PROJECTION_SHA256"] = hashlib.sha256(raw).hexdigest()
    os.environ["HESTIA_PROJECTION_PATH"] = path
    return None


MEMBER_ID = "pi"
_ROLE_PERMITTED = ""
_PROJECTION_ERROR = _load_projection(MEMBER_ID)


# 1. AUTHORITY BOOTSTRAP. Copy byte-for-byte.
# The installed engine only: an explicit HESTIA_SHARED_DIR (the projection renders it; tests and
# the deploy preflight name the tree under test), else $HESTIA_HOME/shared. Never a checkout.
def _authority_dir() -> str:
    explicit = os.environ.get("HESTIA_SHARED_DIR")
    if explicit:
        return os.path.realpath(explicit)
    home = os.environ.get("HESTIA_HOME")
    if not home:
        raise ImportError("HESTIA_HOME is not set; no shared authority can be located")
    return os.path.realpath(os.path.join(home, "shared"))


def _load_gate():
    name = "hestia_single_gate"
    shared = _authority_dir()
    required = os.path.realpath(os.path.join(shared, name + ".py"))
    if not os.path.isfile(required):
        raise ImportError(f"installed common gate unavailable at {required!r}")
    selected_key = os.path.normcase(shared)
    retained = []
    for entry in sys.path:
        try:
            key = os.path.normcase(os.path.realpath(os.fspath(entry) or os.getcwd()))
        except (TypeError, ValueError, OSError):
            retained.append(entry)
            continue
        if key != selected_key:
            retained.append(entry)
    sys.path[:] = [shared, *retained]
    # A same-named module an earlier import left in sys.modules beats sys.path, so the gate's
    # bare sibling imports would bind it (#747). Evict every hestia_* module not loaded from
    # the selected authority.
    prefix = selected_key + os.sep
    for cached_name in [n for n in list(sys.modules) if n.startswith("hestia_")]:
        origin = getattr(sys.modules.get(cached_name), "__file__", None)
        try:
            inside = bool(origin) and os.path.normcase(os.path.realpath(origin)).startswith(prefix)
        except (TypeError, ValueError, OSError):
            inside = False
        if not inside:
            sys.modules.pop(cached_name, None)
    cached = sys.modules.get(name)
    if cached is not None:
        loaded = getattr(cached, "__file__", None)
        if loaded and os.path.realpath(loaded) == required:
            return cached
        sys.modules.pop(name, None)
    spec = importlib.util.spec_from_file_location(name, required)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot construct loader for {required!r}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException as exc:
        sys.modules.pop(name, None)
        raise ImportError("installed common gate failed to initialize") from exc
    loaded = getattr(module, "__file__", None)
    if not loaded or os.path.realpath(loaded) != required:
        sys.modules.pop(name, None)
        raise ImportError(
            f"common gate authority miswire: loaded {loaded!r}, expected {required!r}")
    if getattr(module, "GATE_API_VERSION", None) != REQUIRED_GATE_API:
        sys.modules.pop(name, None)
        raise ImportError(
            f"common gate API mismatch: got {getattr(module, 'GATE_API_VERSION', None)!r}, "
            f"expected {REQUIRED_GATE_API!r}")
    return module


# Exit 2 with text on stderr blocks on every supported harness (Claude Code, Codex and Kimi
# block on exit 2; Gemini denies any exit-2 output). This path runs only when the common gate
# itself is unavailable, so it leaves a local artifact instead of a witnessed record (C7b).
def _emergency_block(reason: str, rule: str = "gate.bootstrap_unavailable") -> int:
    home = os.environ.get("HESTIA_HOME")
    if home:
        try:
            row = {
                "ts": int(time.time()),
                "member": PROFILE.get("member_id", "unknown"),
                "tool": "unknown",
                "cause": "unknown",
                "decision": "deny",
                "rule": rule,
                "verdict_available": False,
                "detail": str(reason)[:200],
                "kind": "gate_unavailable",
            }
            path = os.path.join(home, "telemetry", "gate-unavailable.jsonl")
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(row, sort_keys=True) + "\n")
        except BaseException:
            pass
    sys.stderr.write("hestia: deny [" + rule + "] - " + reason + "\n")
    return 2


# 2. PROFILE AND HARNESS DATA. Replace values, never add policy. Every path is READ from the
# projected environment (`os.environ.get("<KEY>")`, no default): the vault authored it, the
# launcher supplied only the locator, and a default here would be the #943 class.
PROFILE = {
    "member_id": "pi",
    "identity_path": os.environ.get("HESTIA_PI_IDENTITY"),
    "home_markers": (os.environ.get("HESTIA_HARNESS_HOME"),),
    "host_agent": "pi",
    "client_name": "hestia-pi-gate",
    "gate_path": os.path.abspath(__file__),
    "observe_dir": os.environ.get("HESTIA_OBSERVE_DIR"),
    "launch_cwd_env": "",
    # Pi does not hold the review door (no corroborate effector is wired), so it declares none.
    "declares_review_door": False,
}
HARNESS = {
    "name": "pi",
    "event": "PreToolUse",
    "registrations": (
        # The registration the bridge extension reads, beside it in Pi's global extension dir.
        # PI_CODING_AGENT_DIR (pi --agent-dir) moves Pi's agent dir, and the bridge with it.
        {"reader": "json-hook-commands", "layout": "nested",
         "path": "${PI_CODING_AGENT_DIR:-~/.pi/agent}/extensions/hestia/hooks.json"},
    ),
    "timeout_unit_seconds": 1,
    # The bridge refuses an entry without a timeout (it has no default to fall back on).
    "default_timeout_seconds": None,
    "on_timeout": ("fail-closed: the bridge extension kills the hook at the registered timeout "
                   "and returns {block: true}; Pi itself blocks a call whose handler throws"),
    "margin_seconds": 1.5,
}


# 3. HARNESS SYNTAX ADAPTERS. Pure translation/rendering only.
def to_event(gate, raw):
    name = raw.get("hook_event_name")
    if name is not None and name != HARNESS["event"]:
        return None
    args = raw.get("tool_input")
    if args is None:
        args = {}
    if not isinstance(args, dict):
        raise ValueError(f"tool_input is a {type(args).__name__}, not an object")
    tool = raw.get("tool_name")
    tool = tool if isinstance(tool, str) and tool else "?"
    cwd = raw.get("cwd") if isinstance(raw.get("cwd"), str) and raw.get("cwd") else None

    def local(value):
        # Pi's normalizePath reads `file://...` as the local path fileURLToPath makes of it; the
        # law reads paths, so the URL is spelled as that path. A URL Node could not place locally
        # (a host, a query) is refused rather than guessed.
        if not (isinstance(value, str) and value.startswith("file://")):
            return value
        from urllib.parse import unquote as _unquote, urlparse as _urlparse
        parsed = _urlparse(value)
        if parsed.netloc not in ("", "localhost") or parsed.query or parsed.fragment:
            raise ValueError(f"{tool} carries a file URL Pi cannot place locally: {value!r}")
        if "%2f" in parsed.path.lower() or "%00" in parsed.path:
            raise ValueError(f"{tool} carries a file URL with an encoded separator: {value!r}")
        return _unquote(parsed.path)

    ti = dict(args)
    lineage = {"bash": "Bash", "read": "Read", "write": "Write", "edit": "Edit", "ls": "LS",
               "find": "Glob", "grep": "Grep"}.get(tool)
    if lineage in ("Read", "Write", "Edit") and "path" in ti:
        ti["file_path"] = local(ti.pop("path"))
    if lineage == "Edit" and isinstance(ti.get("edits"), list):
        ti["edits"] = [{("old_string" if k == "oldText" else "new_string" if k == "newText" else k): v
                        for k, v in e.items()} if isinstance(e, dict) else e for e in ti["edits"]]
        if len(ti["edits"]) == 1 and isinstance(ti["edits"][0], dict):
            ti.update({k: ti["edits"][0][k] for k in ("old_string", "new_string")
                       if k in ti["edits"][0]})
    if lineage in ("LS", "Glob", "Grep"):
        # Pi's default for an omitted path is the session cwd; written out, the law judges it.
        path = ti.get("path")
        ti["path"] = local(path) if isinstance(path, str) and path else (cwd or ".")
        if lineage == "Glob" and isinstance(ti.get("pattern"), str) and ti["pattern"] \
                and not os.path.isabs(ti["pattern"]):
            # find walks `pattern` from `path`, so that is where the glob lands.
            ti["pattern"] = os.path.join(ti["path"], ti["pattern"])
    # The bridge always sends ctx.cwd. An event without one (a probe, a hand-run hook) that needs
    # a directory -- a relative path, a shell line -- carries that translation fact to the common
    # gate, which owns the refusal (#1756); an absolute path needs none.
    relative = any(isinstance(ti.get(k), str) and ti[k] and not os.path.isabs(ti[k])
                   for k in ("file_path", "path"))
    session = raw.get("session_id")
    tool_use_id = raw.get("tool_use_id")
    return gate.GateEvent(tool=lineage or tool, tool_input=ti, cwd=cwd,
                          session_id=session if isinstance(session, str) else None,
                          tool_use_id=tool_use_id if isinstance(tool_use_id, str) else None,
                          raw=raw, cwd_unresolved=cwd is None and (relative or lineage == "Bash"))


def emit(gate, decision) -> int:
    text = gate.render(decision)
    verdict = {"decision": "deny" if decision.blocks else "allow"}
    if text:
        verdict["reason"] = text
        sys.stderr.write(text + "\n")
    # The ONLY bytes on fd 1, in a full-write loop: the bridge parses fd 1 whole, and a partial
    # or mixed write there is a block, never an allow.
    blob = json.dumps(verdict, ensure_ascii=True).encode("ascii")
    written = 0
    while written < len(blob):
        written += os.write(1, blob[written:])
    return 0


def read_harness_event():
    sys.stdout = sys.stderr
    data = sys.stdin.read()
    if not data.strip():
        raise ValueError("empty hook event")
    event = json.loads(data)
    if not isinstance(event, dict):
        raise ValueError("the hook event is not a JSON object")
    return event


# 4. MAIN. Copy byte-for-byte.
def main() -> int:
    if _PROJECTION_ERROR is not None:
        return _emergency_block(_PROJECTION_ERROR[1], rule=_PROJECTION_ERROR[0])
    try:
        raw = read_harness_event()
    except BaseException as exc:
        return _emergency_block(
            f"the harness event could not be read ({type(exc).__name__}: {exc})",
            rule="gate.event_unreadable")
    try:
        gate = _load_gate()
    except BaseException as exc:
        return _emergency_block(
            f"common gate could not be loaded ({type(exc).__name__}: {exc})")
    try:
        event = to_event(gate, raw)
        if event is None:
            return 0
        bound = gate.harness_bound(HARNESS, os.path.abspath(__file__), _START, cwd=event.cwd)
        decision = gate.decide(event, gate.GateProfile(**PROFILE), bound=bound,
                               permitted_roles=_ROLE_PERMITTED)
        return emit(gate, decision)
    except BaseException as exc:
        return _emergency_block(
            f"shim could not translate/emit the event ({type(exc).__name__}: {exc})")


if __name__ == "__main__":
    raise SystemExit(main())
