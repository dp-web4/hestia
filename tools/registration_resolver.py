#!/usr/bin/env python3
"""Resolve the hook artifacts a member's harness actually registers.

Registration is execution truth. Consumers must not rediscover it from convention
paths or grow harness-specific parsers beside one another.

The resolver only reports facts; it does not install, compare, monitor, or mutate
anything. `deploy/install-members.sh` and `fleet_manifest.py` consume this contract;
the daemon monitor and law/deploy bootstrap remain later consumers.

Machine result states are deliberately not collapsed:

  ok              registration was read; `targets` may legitimately be empty
  not_declared    expects.json declares no registration contract
  not_present     declared registration file is absent on this host
  unreadable      registration exists but cannot be read
  unparseable     registration / relevant command syntax cannot be parsed
  unknown_reader  expects.json names an unsupported reader

Only `ok` means the resolver actually inspected the registration. An `ok` result
also carries `complete`: false means at least one registered command could not be
classified without guessing, so a consumer must not treat the returned target set
as exhaustive.
"""
from __future__ import annotations

import argparse
import ast
import json
import os
import re
import shlex
import stat
from pathlib import Path
from typing import Any

_STATE_RC = {
    "ok": 0,
    "not_declared": 2,
    "not_present": 3,
    "unparseable": 4,
    "unknown_reader": 5,
    "unreadable": 6,
}

_ENV_ASSIGN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=.*$", re.S)
_TOML_COMMAND = re.compile(r"^\s*command\s*=\s*(['\"])(.*)\1\s*(?:#.*)?$")


def _output_only_printf(tokens: list[str]) -> bool:
    if not tokens or tokens[0] != "printf":
        return False
    return all(
        not (token and all(char in ";&|" for char in token))
        and "<" not in token and ">" not in token
        for token in tokens[1:]
    )


def _command_tokens(command: str) -> list[str]:
    """Decode one hook invocation, allowing only an output-only printf fallback after it."""
    if "\n" in command or "\r" in command:
        raise ValueError("registered command must be one line")
    if any(marker in command for marker in ("$(", "`", "<(", ">(")):
        raise ValueError("command or process substitution is not a classifiable single hook invocation")
    lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|")
    lexer.whitespace_split = True
    lexer.commenters = ""
    words = list(lexer)
    tokens = []
    for index, token in enumerate(words):
        if token and all(char in ";&|" for char in token):
            remainder = words[index + 1:]
            if token in {";", "&"} and not remainder:
                break
            if token in {";", "&&", "||"} and _output_only_printf(remainder):
                break
            raise ValueError("registered command must be one hook invocation with only a printf fallback")
        tokens.append(token)
    return tokens
_INTERPRETERS = {
    "python", "python2", "python3", "python.exe", "python3.exe",
    "node", "node.exe", "bash", "sh", "zsh", "ruby", "perl",
}
_PY_NO_VALUE_FLAGS = {
    "-B", "-E", "-I", "-O", "-OO", "-P", "-q", "-s", "-S", "-u", "-v",
}
_PY_VALUE_FLAGS = {"-W", "-X"}


def _result(state: str, **extra: Any) -> dict[str, Any]:
    return {"state": state, **extra}


def _command_with_args(command: str, args: Any) -> str:
    if args is None:
        return command
    if not isinstance(args, list) or not all(isinstance(arg, str) for arg in args):
        raise ValueError("command args must be a list of strings")
    return " ".join([command, *(shlex.quote(arg) for arg in args)])


def _commands_from_json(obj: Any, out: list[tuple[str | None, str]], event: str | None = None) -> None:
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k == "command" and isinstance(v, str):
                out.append((event, _command_with_args(v, obj.get("args"))))
            else:
                next_event = k if event is None and k != "hooks" else event
                _commands_from_json(v, out, next_event)
    elif isinstance(obj, list):
        for v in obj:
            _commands_from_json(v, out, event)


def _toml_array_end(text: str) -> int | None:
    depth = 0
    quote = None
    escaped = False
    for index, char in enumerate(text):
        if quote is not None:
            if escaped:
                escaped = False
            elif char == "\\" and quote == '"':
                escaped = True
            elif char == quote:
                quote = None
        elif char in "'\"":
            quote = char
        elif char == "[":
            depth += 1
        elif char == "]":
            depth -= 1
            if depth == 0:
                return index
    return None


def _toml_args(lines: list[str], index: int) -> tuple[list[str], int]:
    fragments = [lines[index]]
    while True:
        candidate = "\n".join(fragments).split("=", 1)[1].strip()
        end = _toml_array_end(candidate)
        if end is not None:
            trailing = candidate[end + 1:].strip()
            if trailing and not trailing.startswith("#"):
                raise ValueError("unexpected text after command args")
            try:
                parsed = ast.literal_eval(candidate[:end + 1])
            except (SyntaxError, ValueError) as exc:
                raise ValueError("unparseable command args") from exc
            if not isinstance(parsed, list) or not all(isinstance(arg, str) for arg in parsed):
                raise ValueError("command args must be a list of strings")
            return parsed, index + 1
        index += 1
        if index >= len(lines):
            raise ValueError("unterminated command args")
        fragments.append(lines[index])


def _commands_from_toml_text(text: str) -> list[tuple[str | None, str]]:
    """Read event, command and argument assignments used by Codex/Kimi registrations.

    This deliberately remains dependency-free rather than requiring Python 3.11's
    tomllib on operator hosts. A line that purports to declare `command = ...` but
    cannot be read by the supported quoted-string grammar is UNPARSEABLE, never
    silently ignored.

    `command` and `args` are keys of ONE table, in either order (TOML key order is
    not significant). They are collected per table and flushed at the next table
    header or EOF, so `args` can never attach to a command from another table.
    """
    out: list[tuple[str | None, str]] = []
    event = None
    # The current table's own command/args; None means "not assigned here".
    command: str | None = None
    args: list[str] | None = None

    def flush() -> None:
        nonlocal command, args
        if args is not None and command is None:
            raise ValueError("command args have no command in their table")
        if command is not None:
            out.append((event, _command_with_args(command, args)))
        command = None
        args = None

    lines = text.splitlines()
    index = 0
    while index < len(lines):
        raw = lines[index]
        index += 1
        if re.match(r"^\s*\[[^\[\]]+\]\s*(?:#.*)?$", raw):
            # A standard `[table]` header also ends the previous table.
            flush()
            continue
        table = re.match(r"^\s*\[\[([^\]]+)\]\]\s*(?:#.*)?$", raw)
        if table:
            flush()
            name = table.group(1)
            if name == "hooks":
                event = "unparsed"
            elif name.startswith("hooks."):
                suffix = name[len("hooks."):]
                if suffix.endswith(".hooks"):
                    suffix = suffix[:-len(".hooks")]
                if suffix != "hooks":
                    event = suffix
            else:
                event = None
            continue
        assigned_event = re.match(r"^\s*event\s*=\s*(['\"])(.*?)\1\s*$", raw)
        if assigned_event:
            event = assigned_event.group(2)
            continue
        if re.match(r"^\s*args\s*=", raw):
            if args is not None:
                raise ValueError("duplicate command args in one table")
            args, index = _toml_args(lines, index - 1)
            continue
        if not re.match(r"^\s*command\s*=", raw):
            continue
        m = _TOML_COMMAND.match(raw)
        if not m:
            raise ValueError(f"unparseable command assignment: {raw!r}")
        if command is not None:
            raise ValueError("duplicate command in one table")
        command = m.group(2)
    flush()
    return out


def _kind(path: str) -> str:
    try:
        mode = os.stat(path).st_mode
    except FileNotFoundError:
        return "missing"
    except OSError:
        return "unreadable"
    if stat.S_ISREG(mode):
        return "file"
    if stat.S_ISDIR(mode):
        return "directory"
    return "other"


def _expand_path(tok: str) -> str:
    return os.path.abspath(os.path.expandvars(os.path.expanduser(tok)))


def _strip_env_prefix(tokens: list[str]) -> list[str]:
    i = 0
    while i < len(tokens) and _ENV_ASSIGN.match(tokens[i]):
        i += 1
    return tokens[i:]


def _python_script(args: list[str]) -> str | None:
    i = 0
    while i < len(args):
        a = args[i]
        if a == "--":
            return args[i + 1] if i + 1 < len(args) else None
        if a in {"-c", "-m"}:
            return None
        if a in _PY_VALUE_FLAGS:
            i += 2
            continue
        # Attached forms such as `-Wignore` / `-Xdev` consume themselves.
        if (a.startswith("-W") and len(a) > 2) or (a.startswith("-X") and len(a) > 2):
            i += 1
            continue
        if a in _PY_NO_VALUE_FLAGS:
            i += 1
            continue
        if a.startswith("-"):
            # Python's option surface evolves. Guessing whether an unknown option
            # consumes the next token can turn its value into a phantom hook.
            return None
        return a
    return None


def _node_script(args: list[str]) -> str | None:
    if not args:
        return None
    for i, a in enumerate(args):
        if a == "--":
            return args[i + 1] if i + 1 < len(args) else None
        if a.startswith("-"):
            # Node has many options whose values may be separate path-like tokens
            # (`--require X`, `--loader X`, ...). Until that grammar is explicitly
            # modelled, any pre-script option is unclassified rather than guessed.
            return None
        return a
    return None


def _simple_script_interpreter(args: list[str]) -> str | None:
    if not args:
        return None
    if args[0] == "--":
        return args[1] if len(args) > 1 else None
    # bash/ruby/perl all have value-taking options. The common registered-hook
    # shape is simply `<interpreter> /abs/script`; anything more complex needs a
    # reviewed grammar before it can be called complete.
    if args[0].startswith("-"):
        return None
    return args[0]


def _interpreter_script(tokens: list[str]) -> str | None:
    """Return a script operand only for interpreter shapes we can classify exactly."""
    if not tokens:
        return None
    head = os.path.basename(tokens[0]).lower()
    args = tokens[1:]
    if head in {"python", "python2", "python3", "python.exe", "python3.exe"}:
        return _python_script(args)
    if head in {"node", "node.exe"}:
        return _node_script(args)
    if head in {"bash", "sh", "zsh", "ruby", "perl"}:
        return _simple_script_interpreter(args)
    return None


def _expand_hook_operand(value: str, command: str) -> str:
    """Expand only unambiguous HOME/tilde forms; never literalize shell glob or brace expansion."""
    variable = re.compile(r"\$(?:HOME|\{HOME\})")
    remainder = variable.sub("", value)
    if "$" in remainder:
        raise ValueError("only HOME-based shell expansion is a classifiable hook operand")
    if "$" in value and not os.environ.get("HOME"):
        raise ValueError("HOME-based expansion requires HOME to be set")
    if any(char in remainder for char in "*?[]{}"):
        raise ValueError("shell glob or brace expansion is not a classifiable hook operand")
    expanding = "$" in value or value.startswith("~")
    if expanding and "'" in command:
        raise ValueError("single-quoted or mixed-quote expansion is not a classifiable hook operand")
    expanded = os.path.expandvars(os.path.expanduser(value))
    if expanding and any(char.isspace() for char in expanded):
        raise ValueError("an expansion that changes shell word splitting is not a classifiable hook operand")
    if any(char in expanded for char in "*?[]{}"):
        raise ValueError("an expansion containing glob or brace syntax is not a classifiable hook operand")
    return expanded


def _command_target(command: str) -> tuple[str | None, str | None]:
    """Return `(target, reason_if_unclassified)` for one registered command."""
    try:
        tokens = _command_tokens(command)
    except ValueError as e:
        raise ValueError(f"cannot tokenize registered command {command!r}: {e}") from e

    tokens = _strip_env_prefix(tokens)
    if not tokens:
        return None, "empty after environment assignments"

    # `/usr/bin/env VAR=v python3 /abs/hook.py`.
    if os.path.basename(tokens[0]) == "env":
        rest = tokens[1:]
        while rest and (rest[0].startswith("-") or _ENV_ASSIGN.match(rest[0])):
            # `env -S` has its own string grammar; guessing through it would turn
            # a wrapper we do not understand into a confident target.
            if rest[0] == "-S":
                return None, "env -S wrapper not classified"
            rest = rest[1:]
        tokens = rest
        if not tokens:
            return None, "env has no command"

    head = tokens[0]
    expanded_head = _expand_hook_operand(head, command)
    if os.path.basename(expanded_head).lower() in _INTERPRETERS:
        script = _interpreter_script(tokens)
        if script is None:
            return None, "interpreter invocation has no safely classifiable script operand"
        expanded = _expand_hook_operand(script, command)
        if expanded.endswith(";"):
            return None, "literal semicolon in an interpreter script operand is not a classifiable hook artifact"
        if os.path.isabs(expanded):
            return _expand_path(expanded), None
        return None, "interpreter script operand is not absolute"

    if os.path.isabs(expanded_head):
        if expanded_head.endswith(";"):
            return None, "literal semicolon in a command artifact is not a classifiable hook artifact"
        return _expand_path(expanded_head), None

    # Do not scan arbitrary arguments for absolute paths. That was the CBP
    # `--workspace /abs/dir` phantom. A command whose executable is not itself an
    # absolute artifact and not a known interpreter is recorded as unclassified.
    return None, "command head is neither an absolute artifact nor a known interpreter"


def resolve_registration(
    expects_path: str | os.PathLike[str],
    home: str | os.PathLike[str] | None = None,
) -> dict[str, Any]:
    expects = Path(expects_path)
    try:
        manifest = json.loads(expects.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        return _result("unparseable", expects=str(expects), error=str(e))

    install = manifest.get("install") or {}
    reg = install.get("registration") or {}
    segs = reg.get("path") or []
    reader = reg.get("reader") or ""
    member = expects.parent.name
    if not isinstance(segs, list) or not segs or not reader:
        return _result("not_declared", member=member, expects=str(expects))
    if not all(isinstance(s, str) and s for s in segs):
        return _result(
            "unparseable",
            member=member,
            expects=str(expects),
            error="registration.path must be non-empty string segments",
        )
    if reader not in {"json-hook-commands", "toml-hook-commands"}:
        return _result(
            "unknown_reader", member=member, expects=str(expects), reader=reader
        )

    root = Path(home) if home is not None else Path.home()
    registration = root.joinpath(*segs)
    try:
        text = registration.read_text(encoding="utf-8")
    except FileNotFoundError:
        return _result(
            "not_present",
            member=member,
            expects=str(expects),
            reader=reader,
            registration_path=str(registration),
        )
    except (PermissionError, OSError) as e:
        return _result(
            "unreadable",
            member=member,
            expects=str(expects),
            reader=reader,
            registration_path=str(registration),
            error=str(e),
        )

    try:
        commands: list[tuple[str | None, str]] = []
        if reader == "json-hook-commands":
            _commands_from_json(json.loads(text), commands)
        else:
            commands = _commands_from_toml_text(text)

        targets: list[dict[str, Any]] = []
        discarded: list[dict[str, str]] = []
        unclassified: list[dict[str, str]] = []
        seen: set[tuple[str | None, str]] = set()
        for event, command in commands:
            target, why = _command_target(command)
            if target is None:
                unclassified.append({"event": event, "command": command, "reason": why or "unclassified"})
                continue
            kind = _kind(target)
            if kind == "directory":
                discarded.append(
                    {"event": event, "path": target, "reason": "existing directory is not a hook artifact"}
                )
                continue
            identity = (event, target)
            if identity in seen:
                continue
            seen.add(identity)
            targets.append(
                {
                    "event": event,
                    "path": target,
                    "basename": os.path.basename(target),
                    "exists": kind != "missing",
                    "kind": kind,
                }
            )
    except (ValueError, TypeError) as e:
        return _result(
            "unparseable",
            member=member,
            expects=str(expects),
            reader=reader,
            registration_path=str(registration),
            error=str(e),
        )

    return _result(
        "ok",
        member=member,
        expects=str(expects),
        reader=reader,
        registration_path=str(registration),
        gate_events=manifest.get("gate") or [],
        commands_seen=len(commands),
        events_seen=sorted({event for event, _ in commands if event is not None}),
        complete=(len(unclassified) == 0),
        targets=targets,
        discarded=discarded,
        unclassified_commands=unclassified,
    )


# ---- retirement (#1874) ---------------------------------------------------------------------
# A retired member's expects.json carries `retired: {date, reason, ref, replaced_by?, binary?}`.
# This is THE reader: deploy/register-members.py imports it and deploy/install-members.sh runs it
# through `--retired`, so the installer and the registrar can never disagree about a member.
_RETIRED_FIELDS = ("date", "reason", "ref")
_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_BINARY = re.compile(r"^[A-Za-z0-9._+-]+$")

# `--retired` exit codes. They are deliberately NOT 1: an uncaught exception exits 1, and a crash
# must never read as "retired" (a retired member is skipped, so that misreading would silently
# stop installing every member). The installer treats any other code as fatal.
RETIRED_RC_ACTIVE = 0
RETIRED_RC_RETIRED = 10
RETIRED_RC_MALFORMED = 11


def retirement_of(doc, plugins: str, member: str):
    """-> (retired, refusal). (None, None): not retired. (dict, None): retired and well formed.
    (None, str): the block is malformed, and the member must be refused, not guessed at."""
    if not isinstance(doc, dict) or "retired" not in doc:
        return None, None
    r = doc.get("retired")
    if not isinstance(r, dict):
        return None, "`retired` is not an object {date, replaced_by, reason, ref}"
    for k in _RETIRED_FIELDS:
        if not isinstance(r.get(k), str) or not r[k].strip():
            return None, f"`retired.{k}` is missing or empty"
    if not _DATE.match(r["date"]):
        return None, f"`retired.date` {r['date']!r} is not YYYY-MM-DD"
    rb = r.get("replaced_by")
    if rb is not None:
        if not isinstance(rb, str) or not _BINARY.match(rb) or rb.startswith(".") or rb == member:
            return None, f"`retired.replaced_by` {rb!r} does not name another member"
        try:
            with open(os.path.join(plugins, rb, "expects.json"), encoding="utf-8") as fh:
                other = json.load(fh)
        except (OSError, ValueError):
            return None, f"`retired.replaced_by` names {rb!r}, which has no readable plugins/{rb}/expects.json"
        if isinstance(other, dict) and "retired" in other:
            return None, f"`retired.replaced_by` names {rb!r}, which is itself retired"
    b = r.get("binary")
    if b is not None and (not isinstance(b, str) or not _BINARY.match(b)):
        return None, f"`retired.binary` {b!r} is not a bare executable name"
    return r, None


def retired_cli(expects: str) -> int:
    """`--retired <expects.json>`: print one line and exit RETIRED_RC_*. An unreadable or
    unparseable file is ACTIVE here on purpose: the resolver's own run refuses it right after."""
    path = os.path.abspath(expects)
    member = os.path.basename(os.path.dirname(path))
    try:
        with open(path, encoding="utf-8") as fh:
            doc = json.load(fh)
    except (OSError, ValueError):
        return RETIRED_RC_ACTIVE
    retired, bad = retirement_of(doc, os.path.dirname(os.path.dirname(path)), member)
    if bad:
        print(bad)
        return RETIRED_RC_MALFORMED
    if retired:
        rb = retired.get("replaced_by")
        print(f"retired {retired['date']} ({retired['ref']})" + (f", replaced by {rb}" if rb else ""))
        return RETIRED_RC_RETIRED
    return RETIRED_RC_ACTIVE


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("expects", help="member plugins/<member>/expects.json")
    ap.add_argument("--home", help="override HOME for registration resolution / tests")
    ap.add_argument("--retired", action="store_true",
                    help="only report the member's retirement: exit 0 active, 10 retired, 11 malformed")
    ns = ap.parse_args(argv)
    if ns.retired:
        return retired_cli(ns.expects)
    result = resolve_registration(ns.expects, ns.home)
    print(json.dumps(result, indent=2, sort_keys=True))
    return _STATE_RC[result["state"]]


if __name__ == "__main__":
    raise SystemExit(main())
