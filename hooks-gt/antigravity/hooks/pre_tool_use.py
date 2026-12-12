#!/usr/bin/env python3
# hestia-gt-sha256: 639da950091c7cc4ccb1747aeaa094daf2bcf77ec1bc3c454b707d058b68092f  (published ground truth; manifest: hooks-gt)
"""Hestia PreToolUse gate for Google Antigravity CLI (`agy`): the certified shim (#1746).

This file is `plugins/_template/shim_template.py` with this harness's data and adapters. It
translates Antigravity's PreToolUse event into a GateEvent in the lineage vocabulary the law is
written in, asks the common gate (`$HESTIA_HOME/shared/hestia_single_gate.py`) to decide inside
the deadline this harness's real registration allows, and renders the verdict. Every law-bearing
step is the common gate's.

HARNESS FACTS (data below, not code), read from Google's documentation
(antigravity.google/docs/hooks and /docs/build-plugins, read 2026-11-28) and, for the event, from
the CLI's own PreToolUse stdin, captured live by the seat itself on 2026-12-01 (agy's first
session on cbp; #1746 ask 4). Closed source, so not source-verified like gemini:
  - registration: `~/.gemini/config/hooks.json` (global) or `<workspace>/.agents/hooks.json`.
    The top level is keyed by an arbitrary hook GROUP name; hestia's group is named `hooks`, so
    the file reads exactly as the nested `hooks.<Event>[].hooks[].command` layout every other
    JSON harness uses, and the registration readers need no new shape. `timeout` in SECONDS, 30
    when an entry declares none. `/hooks` in the TUI lists what loaded.
  - the event is camelCase `toolCall: {name, args, id}` plus `conversationId`, `cwd`,
    `workspacePaths`, `hookEventName`, `stepIdx`, and the argument keys are PascalCase.
    MEASURED (the CLI): `read_file {Path}`, `write_file {Path, Content, Overwrite}`,
    `edit_file {Path, Target, Replacement}`, `run_command {CommandLine, WaitMsBeforeAsync}` with
    no per-call `Cwd`, and a top-level `cwd`. DOCUMENTED (the IDE), not seen live: `view_file
    {AbsolutePath}`, `write_to_file {TargetFile, CodeContent}`, `replace_file_content`, `list_dir`,
    `find_by_name`, `grep_search`, `read_url_content`, run_command's `Cwd`. Both are translated.
    The shim shipped with the documented names only, and the CLI's file tools reached the law with
    no path at all (allowed, unjudged); so a PascalCase path-like key in NEITHER table is refused.
  - the verdict is ONE JSON object on stdout at exit 0, `decision` REQUIRED (`allow` hands on to
    the next hook or the default policy; `deny` hard-blocks). A non-zero exit "is logged as a hook
    execution error and ignored (failing open)". A third-party report (manaflow-ai/cmux#5358)
    says a killed hook denied; the docs say nothing about a timeout. Treated as fail-open.
  - so exit 2, the template's emergency channel, does NOT block here. The registration carries
    the backstop: the gate line ends `|| printf '<deny JSON>'`, so a gate that cannot load, read
    the event or decide still prints a deny (see hooks.json and the README).

HARNESS-DIFFERENCE: read_harness_event - fd 1 is the verdict channel, so sys.stdout is rebound to stderr before anything else runs; then one JSON object on stdin.
HARNESS-DIFFERENCE: to_event - antigravity's vocabulary, the CLI's measured names (read_file/write_file/edit_file with `Path`, run_command/CommandLine) and the IDE's documented ones (view_file/AbsolutePath, write_to_file and replace_file_content/TargetFile, list_dir, find_by_name, grep_search, read_url_content/Url, search_web), becomes the lineage vocabulary; a PascalCase path-like key in neither table is refused, not passed through unjudged; the directory is run_command's per-call `Cwd`, else the event's `cwd`, else the one workspace root, and a shell line is rendered as the `cd <dir> && <line>` it executes, so the directory is judged as reach; `conversationId` is the session.
HARNESS-DIFFERENCE: emit - EVERY verdict is exit 0 with one stdout JSON object carrying the required `decision` (allow included): a non-zero exit is ignored by this harness, so it can carry no verdict.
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


MEMBER_ID = "antigravity"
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
    "member_id": "antigravity",
    "identity_path": os.environ.get("HESTIA_ANTIGRAVITY_IDENTITY"),
    "home_markers": (os.environ.get("HESTIA_HARNESS_HOME"),),
    "host_agent": "antigravity",
    "client_name": "hestia-antigravity-gate",
    "gate_path": os.path.abspath(__file__),
    "observe_dir": os.environ.get("HESTIA_OBSERVE_DIR"),
    "launch_cwd_env": "",
    # antigravity does not hold the review door (no corroborate effector), so it declares none.
    "declares_review_door": False,
}
HARNESS = {
    "name": "antigravity",
    "event": "PreToolUse",
    "registrations": (
        {"reader": "json-hook-commands", "layout": "nested", "path": "~/.gemini/config/hooks.json"},
        {"reader": "json-hook-commands", "layout": "nested", "path": "{cwd}/.agents/hooks.json"},
    ),
    "timeout_unit_seconds": 1,
    "default_timeout_seconds": 30,
    "on_timeout": ("fail-open (documented for a non-zero exit; a timeout is undocumented and "
                   "treated the same): antigravity logs the hook error and runs the tool"),
    "margin_seconds": 1.5,
}


# 3. HARNESS SYNTAX ADAPTERS. Pure translation/rendering only.
def to_event(gate, raw):
    call = raw.get("toolCall")
    if not isinstance(call, dict):
        raise ValueError("the event carries no toolCall object; it is not a PreToolUse event")
    args = call.get("args")
    if isinstance(args, str):
        args = json.loads(args) if args.strip() else {}
    if args is None:
        args = {}
    if not isinstance(args, dict):
        raise ValueError(f"toolCall.args is a {type(args).__name__}, not an object")
    tool = call.get("name")
    tool = tool if isinstance(tool, str) and tool else "?"
    # TWO VOCABULARIES. The CLI's is MEASURED (its own PreToolUse stdin, 2026-12-01): read_file,
    # write_file and edit_file keyed `Path`; lazy MCP calls dispatch through `call_mcp_tool`
    # (`ServerName`, `ToolName`, `Arguments`), `list_resources` (`ServerName`), and `read_resource`
    # (`ServerName`, `Uri`). The IDE's is DOCUMENTED and was the only one here, so every CLI file
    # act reached the law with no path and was allowed unjudged.
    lineage_tool = {"run_command": "Shell",
                    "read_file": "Read", "write_file": "Write", "edit_file": "Edit",
                    "write_to_file": "Write",
                    "replace_file_content": "Edit", "multi_replace_file_content": "Edit",
                    "view_file": "Read", "list_dir": "Read", "find_by_name": "Glob",
                    "grep_search": "Grep", "read_url_content": "WebFetch",
                    "search_web": "WebSearch"}
    lineage_arg = {"CommandLine": "command",
                   "Path": "file_path", "Content": "content", "Target": "old_string",
                   "Replacement": "new_string",
                   "AbsolutePath": "file_path",
                   "TargetFile": "file_path", "CodeContent": "content",
                   "TargetContent": "old_string", "ReplacementContent": "new_string",
                   "DirectoryPath": "path", "SearchDirectory": "path", "SearchPath": "path",
                   "Pattern": "pattern", "Query": "pattern", "Url": "url"}
    # A PascalCase key in NEITHER table is a vocabulary this shim does not know. Passed through,
    # the law finds no path under it and allows the act unjudged, which is how the CLI's `Path`
    # went by. (PascalCase is this harness's own argument spelling; an MCP tool's lower/camelCase
    # keys are not touched.) An untranslated key is refused on either of two readings, the second
    # from the review of #1770 (Nova, mcnugget-claude: `move_file {Path, Destination: <gate>}`
    # translated with the gate file unread):
    #   its NAME reads as a path or as the other end of a move (`Destination`, `NewName`, `To`);
    #   its VALUE is an absolute or home path, whatever the name.
    # Not every untranslated key: agy's own non-file tools (browser_click {Selector}) carry keys
    # this shim has no reason to know, and refusing them all would refuse the tools.
    # `Target` is an edit's old text and nothing else: under any other tool it is untranslated,
    # never filed as payload, where a destination would ride past the law.
    if lineage_tool.get(tool) != "Edit":
        lineage_arg.pop("Target")
    reach = ("path", "paths", "file", "files", "dir", "directory", "directories", "folder",
             "destination", "dest", "source", "src", "target", "name", "location", "output")
    mcp_wrapper_keys = {"call_mcp_tool": ("ServerName", "ToolName", "Arguments"),
                        "list_resources": ("ServerName",),
                        "read_resource": ("ServerName", "Uri")}.get(tool, ())
    unknown = sorted(k for k, v in args.items() if isinstance(k, str) and k[:1].isupper()
                     and k not in lineage_arg and k not in mcp_wrapper_keys and k != "Cwd"
                     and (k in ("To", "From", "Into", "Out") or k.lower().endswith(reach)
                          or (isinstance(v, str) and (os.path.isabs(v) or v.startswith("~")))))
    if unknown:
        raise ValueError(
            f"{tool} carries {unknown[0]!r}, a path-like argument this shim has no translation "
            f"for: its reach cannot be read, so the act is refused (the shim's vocabulary tables "
            f"need this key; report it)")
    if mcp_wrapper_keys:
        import re as _re
        # Policy identity must be injective across (wrapper, ServerName, ToolName): refuse
        # whitespace/punctuation/delimiters rather than normalizing, forbid `__` and leading or
        # trailing `_` in both halves so `mcp__<server>__<tool>` always splits uniquely into 3
        # segments, and place resource wrappers in the disjoint 4-segment namespace
        # `mcp__<server>__resource__(list|read)` so they can never collide with a server tool
        # named `list_resources` or `read_resource` (#1821 review).
        mcp_id = _re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?")
        server = args.get("ServerName")
        if not isinstance(server, str) or not mcp_id.fullmatch(server) or "__" in server:
            raise ValueError(f"{tool} carries an invalid or ambiguous ServerName {server!r}")
        if tool == "call_mcp_tool":
            mcp_tool = args.get("ToolName")
            if not isinstance(mcp_tool, str) or not mcp_id.fullmatch(mcp_tool) or "__" in mcp_tool:
                raise ValueError(f"call_mcp_tool carries an invalid or ambiguous ToolName {mcp_tool!r}")
            inner = args.get("Arguments")
            if isinstance(inner, str):
                inner = json.loads(inner) if inner.strip() else {}
            if inner is None:
                inner = {}
            if not isinstance(inner, dict):
                raise ValueError(f"call_mcp_tool.Arguments is a {type(inner).__name__}, not an object")
            tool = f"mcp__{server}__{mcp_tool}"
            ti = dict(inner)
        elif tool == "list_resources":
            tool = f"mcp__{server}__resource__list"
            ti = {k: v for k, v in args.items() if k != "ServerName"}
        else:
            from urllib.parse import unquote as _unquote, urlparse as _urlparse
            uri = args.get("Uri")
            if (not isinstance(uri, str) or not uri or uri != uri.strip()
                    or any(ord(c) < 32 for c in uri)):
                raise ValueError(f"read_resource carries an invalid or ambiguous Uri {uri!r}")
            tool = f"mcp__{server}__resource__read"
            ti = {k: v for k, v in args.items() if k not in ("ServerName", "Uri")}
            ti["uri"] = uri
            ti["url"] = uri
            parsed = _urlparse(uri)
            if parsed.scheme.lower() == "file":
                if not uri[:7].lower() == "file://":
                    raise ValueError(f"read_resource refuses non-canonical file URI {uri!r}")
                if parsed.netloc.lower() not in ("", "localhost"):
                    raise ValueError(
                        f"read_resource refuses file URI with nonlocal authority {parsed.netloc!r}")
                if parsed.params or parsed.query or parsed.fragment:
                    raise ValueError(
                        f"read_resource refuses file URI with params/query/fragment {uri!r}")
                raw_path = parsed.path
                low_path = raw_path.lower()
                if ("%2f" in low_path or "%5c" in low_path or "%00" in low_path
                        or "\\" in raw_path or "\x00" in raw_path):
                    raise ValueError(
                        f"read_resource refuses file URI with encoded separator or NUL {uri!r}")
                decoded = _unquote(raw_path)
                if not decoded.startswith("/") or "\\" in decoded or "\x00" in decoded:
                    raise ValueError(
                        f"read_resource refuses file URI whose local path cannot be established {uri!r}")
                ti["file_path"] = decoded
    else:
        ti = {lineage_arg.get(k, k): v for k, v in args.items()}
    cwd = args.get("Cwd") if isinstance(args.get("Cwd"), str) and args.get("Cwd") else None
    cwd_unresolved = False
    if cwd is None:
        # The CLI states the directory once, on the event (`cwd`), and has no per-call Cwd.
        cwd = raw.get("cwd") if isinstance(raw.get("cwd"), str) and raw.get("cwd") else None
    if cwd is None:
        # NO PER-CALL Cwd: THE WORKSPACE ROOT ONLY WHEN THERE IS EXACTLY ONE. A guessed first root
        # (or none) judged a relative write from a directory nobody chose, and HUB, then Nova on
        # #1754, measured `allow` for a relative write/edit/shell with zero or two roots while the
        # same act with an explicit directory was denied. Zero or several roots and an input that
        # needs a directory carries that translation fact to the common gate (#1756).
        roots = raw.get("workspacePaths")
        roots = [r for r in roots if isinstance(r, str) and r] if isinstance(roots, list) else []
        if len(roots) == 1:
            cwd = roots[0]
        else:
            # A Cwd-less shell line with zero or several roots is refused too. Nova on #1754 measured
            # `echo pwned > pre_tool_use.py` and `touch pre_tool_use.py` ALLOWED with no roots: a line
            # whose relative words name nothing until a directory is known was judged from none. The
            # shim cannot tell which lines are relative without parsing the shell, which is the
            # engine's law, so the directory is required, not guessed; agy states Cwd per call.
            relative = [ti[k] for k in ("file_path", "path")
                        if isinstance(ti.get(k), str) and ti[k] and not os.path.isabs(ti[k])]
            shell = tool == "run_command" and isinstance(ti.get("command"), str)
            if relative or shell:
                cwd_unresolved = True
    if tool == "run_command" and cwd and isinstance(ti.get("command"), str):
        # The model picks run_command's directory per call (or the one workspace root runs it);
        # what runs is `cd <dir> && <line>`, and spelled that way the law reads the directory as
        # reach (a relative path in the line is otherwise judged from nowhere in particular).
        import shlex as _shlex
        ti["command"] = f"cd {_shlex.quote(cwd)} && {ti['command']}"
    session = raw.get("conversationId")
    return gate.GateEvent(tool=lineage_tool.get(tool, tool), tool_input=ti, cwd=cwd,
                          session_id=session if isinstance(session, str) else None,
                          tool_use_id=None, raw=raw, cwd_unresolved=cwd_unresolved)


def emit(gate, decision) -> int:
    text = gate.render(decision)
    verdict = {"decision": "deny" if decision.blocks else "allow"}
    if text:
        verdict["reason"] = text
        sys.stderr.write(text + "\n")
    # Written as the ONLY bytes on fd 1, in a full-write loop: what this harness does with
    # truncated JSON is undocumented, and ASCII keeps a partial write from splitting a character.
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
