"""Regression tests for tools/registration_resolver.py.

Run bare by tools/ci_discovery.py and under unittest/pytest alike.
"""
from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import registration_resolver as rr  # noqa: E402


class RegistrationResolverTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.home = self.root / "home"
        self.repo = self.root / "repo"
        self.home.mkdir()
        self.repo.mkdir()

    def tearDown(self):
        self.tmp.cleanup()

    def expects(self, member="claude-code", reader="json-hook-commands", path=None):
        d = self.repo / "plugins" / member
        d.mkdir(parents=True, exist_ok=True)
        p = d / "expects.json"
        reg = {}
        if reader is not None:
            reg["reader"] = reader
        if path is not None:
            reg["path"] = path
        payload = {"install": {"registration": reg}}
        p.write_text(json.dumps(payload), encoding="utf-8")
        return p

    def reg_json(self, rel, commands):
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(
            json.dumps({"hooks": [{"hooks": [{"command": c} for c in commands]}]}),
            encoding="utf-8",
        )
        return p

    def touch(self, rel):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text("# hook\n", encoding="utf-8")
        return p.resolve()

    def test_bare_absolute_hook_is_target(self):
        hook = self.touch("hooks/bare.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [str(hook)])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertTrue(r["complete"])
        self.assertEqual([x["path"] for x in r["targets"]], [str(hook)])

    def test_interpreter_and_env_prefix_find_script_not_interpreter(self):
        a = self.touch("hooks/a.py")
        b = self.touch("hooks/b.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"python3 {a}", f"MODE=strict python3 -u {b}"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertEqual({x["path"] for x in r["targets"]}, {str(a), str(b)})
        self.assertTrue(r["complete"])

    def test_absolute_interpreter_resolves_its_script_not_the_interpreter(self):
        hook = self.touch("hooks/absolute.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"{sys.executable} {hook}"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertTrue(r["complete"])
        self.assertEqual([x["path"] for x in r["targets"]], [str(hook)])

    def test_json_bare_interpreter_uses_separate_args(self):
        hook = self.touch("hooks/arguments.py")
        rel = [".gemini", "settings.json"]
        e = self.expects(member="gemini", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(json.dumps({"mcpServers": {"example": {
            "command": "python3", "args": ["-u", str(hook)],
        }}}), encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertTrue(r["complete"])
        self.assertEqual(r["commands_seen"], 1)
        self.assertEqual(r["targets"][0]["path"], str(hook))
        self.assertEqual(r["targets"][0]["event"], "mcpServers")

    def test_toml_bare_interpreter_uses_separate_args(self):
        hook = self.touch("hooks/session-end.js")
        rel = [".codex", "config.toml"]
        e = self.expects(member="codex", reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(
            '[[hooks.SessionEnd]]\ncommand = "node"\n'
            f'args = [\n  "{hook}",\n]\n',
            encoding="utf-8",
        )
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertTrue(r["complete"])
        self.assertEqual(r["commands_seen"], 1)
        self.assertEqual(r["targets"][0]["path"], str(hook))
        self.assertEqual(r["targets"][0]["event"], "SessionEnd")

    def test_toml_multiline_args_does_not_consume_the_next_hook(self):
        first = self.touch("hooks/first.js")
        second = self.touch("hooks/second.js")
        rel = [".codex", "config.toml"]
        e = self.expects(member="codex", reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(
            '[[hooks.SessionEnd]]\ncommand = "node"\n'
            f'args = [\n  "{first}",\n]\n'
            '[[hooks.PostToolUse]]\ncommand = "node"\n'
            f'args = ["{second}"]\n',
            encoding="utf-8",
        )
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertTrue(r["complete"])
        self.assertEqual(r["commands_seen"], 2)
        self.assertEqual(
            [(target["event"], target["path"]) for target in r["targets"]],
            [("SessionEnd", str(first)), ("PostToolUse", str(second))],
        )

    def test_bare_interpreter_without_args_remains_unclassified(self):
        rel = [".codex", "config.toml"]
        e = self.expects(member="codex", reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text('[[hooks.SessionEnd]]\ncommand = "node"\n', encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertFalse(r["complete"])
        self.assertEqual(r["targets"], [])

    def test_non_string_args_are_unparseable(self):
        hook = self.touch("hooks/arguments.py")
        rel = [".gemini", "settings.json"]
        e = self.expects(member="gemini", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(json.dumps({"mcpServers": {"example": {
            "command": "python3", "args": [str(hook), 7],
        }}}), encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "unparseable")

    def test_node_value_option_is_unclassified_not_a_phantom_hook(self):
        module = self.touch("node/preload.js")
        script = self.touch("node/hook.js")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"node --require {module} {script}"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertFalse(r["complete"])
        self.assertEqual(r["targets"], [])
        self.assertEqual(len(r["unclassified_commands"]), 1)

    def test_unknown_python_option_is_unclassified_not_argv_guessing(self):
        value = self.touch("python/option-value")
        script = self.touch("python/hook.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"python3 --future-option {value} {script}"])
        r = rr.resolve_registration(e, self.home)
        self.assertFalse(r["complete"])
        self.assertEqual(r["targets"], [])

    def test_same_basename_at_two_paths_is_not_deduplicated(self):
        a = self.touch("one/pre_tool_use.py")
        b = self.touch("two/pre_tool_use.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"python3 {a}", f"python3 {b}"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(len(r["targets"]), 2)
        self.assertEqual(
            [x["basename"] for x in r["targets"]],
            ["pre_tool_use.py", "pre_tool_use.py"],
        )

    def test_missing_hook_is_preserved_as_the_finding(self):
        missing = (self.root / "hooks" / "dead.py").resolve()
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"python3 {missing}"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(
            r["targets"],
            [
                {
                    "event": None,
                    "path": str(missing),
                    "basename": "dead.py",
                    "exists": False,
                    "kind": "missing",
                }
            ],
        )

    def test_existing_directory_is_not_a_hook_target(self):
        d = self.root / "workspace"
        d.mkdir()
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [str(d.resolve())])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["targets"], [])
        self.assertEqual(len(r["discarded"]), 1)
        self.assertIn("directory", r["discarded"][0]["reason"])

    def test_absolute_option_value_on_unknown_binary_is_not_a_phantom_hook(self):
        d = self.root / "workspace"
        d.mkdir()
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, [f"hestia-agent-inventory --workspace {d.resolve()} --brief"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["targets"], [])
        self.assertFalse(r["complete"])
        self.assertEqual(len(r["unclassified_commands"]), 1)

    def test_unclassified_is_not_silently_none_registered(self):
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        self.reg_json(rel, ["custom-wrapper relative-hook.py"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertEqual(r["commands_seen"], 1)
        self.assertFalse(r["complete"])
        self.assertEqual(r["targets"], [])

    def test_absent_registration_is_not_present_not_empty_ok(self):
        e = self.expects(path=[".claude", "missing.json"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "not_present")
        self.assertNotIn("targets", r)

    def test_unreadable_registration_is_distinct(self):
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        p = self.home.joinpath(*rel)
        p.mkdir(parents=True)
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "unreadable")

    def test_malformed_json_registration_is_unparseable(self):
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True)
        p.write_text("{not-json", encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "unparseable")

    def test_unknown_reader_is_loud_before_touching_host(self):
        e = self.expects(reader="invented-reader", path=["x"])
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "unknown_reader")

    def test_no_registration_contract_is_not_declared(self):
        e = self.expects(reader=None, path=None)
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "not_declared")

    def test_toml_reader_matches_interpreter_shape(self):
        hook = self.touch("hooks/codex.py")
        rel = [".codex", "config.toml"]
        e = self.expects(member="codex", reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True)
        p.write_text(f'command = "python3 {hook}"\n', encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "ok")
        self.assertEqual([x["path"] for x in r["targets"]], [str(hook)])

    def test_json_targets_keep_their_hook_events(self):
        gate = self.touch("hooks/gate.py")
        witness = self.touch("hooks/witness.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(json.dumps({"hooks": {
            "PreToolUse": [{"hooks": [{"command": f"python3 {gate}"}]}],
            "PostToolUse": [{"hooks": [{"command": f"python3 {witness}"}]}],
        }}), encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["events_seen"], ["PostToolUse", "PreToolUse"])
        self.assertEqual([t["event"] for t in r["targets"]], ["PreToolUse", "PostToolUse"])

    def test_flat_toml_targets_keep_their_hook_events(self):
        gate = self.touch("hooks/gate.py")
        witness = self.touch("hooks/witness.py")
        rel = [".kimi-code", "config.toml"]
        e = self.expects(member="kimi", reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True)
        p.write_text(
            f'[[hooks]]\nevent = "PreToolUse"\ncommand = "python3 {gate}"\n'
            f'[[hooks]]\nevent = "PostToolUse"\ncommand = "python3 {witness}"\n',
            encoding="utf-8",
        )
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["events_seen"], ["PostToolUse", "PreToolUse"])
        self.assertEqual([t["event"] for t in r["targets"]], ["PreToolUse", "PostToolUse"])

    def test_real_vendor_registration_shapes_keep_event_identity(self):
        gate = self.touch("hooks/gate.py")
        nested_gate = self.touch("hooks/nested/gate.py")
        witness = self.touch("hooks/witness.py")
        start = self.touch("hooks/start.sh")
        cases = [
            (
                "claude-code", [".claude", "settings.json"], "json-hook-commands",
                {"hooks": {
                    "PreToolUse": [
                        {"matcher": "Bash", "hooks": [
                            {"type": "command", "command": f"python3 {gate}"}]},
                        {"matcher": "Read", "hooks": [
                            {"type": "command", "command": f"python3 {nested_gate}"}]},
                    ],
                    "PostToolUse": [{"matcher": "*", "hooks": [
                        {"type": "command", "command": f"python3 {witness}"}]}],
                    "SessionStart": [{"hooks": [
                        {"type": "command", "command": f"bash {start}"}]}],
                }},
                "PreToolUse", "PostToolUse",
            ),
            (
                "codex", [".codex", "config.toml"], "toml-hook-commands",
                f'''[features]
codex_hooks = true

[[hooks.PreToolUse]]
matcher = ".*"

[[hooks.PreToolUse.hooks]]
type = "command"
command = "python3 {gate}"

[[hooks.PreToolUse]]
matcher = "shell"

[[hooks.PreToolUse.hooks]]
type = "command"
command = "python3 {nested_gate}"

[[hooks.PostToolUse]]
matcher = ".*"

[[hooks.PostToolUse.hooks]]
type = "command"
command = "python3 {witness}"

[[hooks.SessionStart]]

[[hooks.SessionStart.hooks]]
type = "command"
command = "bash {start}"
''',
                "PreToolUse", "PostToolUse",
            ),
            (
                "kimi", [".kimi-code", "config.toml"], "toml-hook-commands",
                f'''[[hooks]]
event = "PreToolUse"
command = "HESTIA_HOME=/tmp/hestia python3 {gate}"
timeout = 15

[[hooks]]
event = "PreToolUse"
command = "python3 {nested_gate}"
timeout = 15

[[hooks]]
event = "PostToolUse"
command = "python3 {witness}"
timeout = 10

[[hooks]]
event = "SessionStart"
command = "bash {start}"
timeout = 15
''',
                "PreToolUse", "PostToolUse",
            ),
            (
                "gemini", [".gemini", "settings.json"], "json-hook-commands",
                {"hooks": {
                    "BeforeTool": [
                        {"matcher": "run_shell_command", "hooks": [
                            {"type": "command", "command": f"python3 {gate}"}]},
                        {"matcher": "read_file", "hooks": [
                            {"type": "command", "command": f"python3 {nested_gate}"}]},
                    ],
                    "AfterTool": [{"matcher": "*", "hooks": [
                        {"type": "command", "command": f"python3 {witness}"}]}],
                    "SessionStart": [{"hooks": [
                        {"type": "command", "command": f"bash {start}"}]}],
                }},
                "BeforeTool", "AfterTool",
            ),
        ]
        for member, rel, reader, document, gate_event, witness_event in cases:
            with self.subTest(member=member):
                e = self.expects(member=member, reader=reader, path=rel)
                p = self.home.joinpath(*rel)
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(
                    json.dumps(document) if isinstance(document, dict) else document,
                    encoding="utf-8",
                )
                r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "ok")
                self.assertTrue(r["complete"])
                self.assertEqual(r["commands_seen"], 4)
                self.assertEqual(
                    r["events_seen"], sorted({gate_event, witness_event, "SessionStart"})
                )
                self.assertEqual(
                    [(t["event"], t["path"]) for t in r["targets"]],
                    [(gate_event, str(gate)), (gate_event, str(nested_gate)),
                     (witness_event, str(witness)), ("SessionStart", str(start))],
                )

    def test_shared_hook_path_keeps_distinct_event_registrations(self):
        shared = self.touch("hooks/shared.py")
        rel = [".claude", "settings.json"]
        e = self.expects(path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True)
        group = [{"hooks": [{"type": "command", "command": f"python3 {shared}"}]}]
        p.write_text(json.dumps({"hooks": {
            "PostToolUse": group,
            "PreToolUse": group,
        }}), encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(
            [(t["event"], t["path"]) for t in r["targets"]],
            [("PostToolUse", str(shared)), ("PreToolUse", str(shared))],
        )

    def reg_toml(self, rel, text, member="codex"):
        e = self.expects(member=member, reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
        return rr.resolve_registration(e, self.home)

    def test_toml_args_before_command_in_one_table(self):
        # NOVA 11-25: TOML key order is not significant; args may precede command.
        inline = self.touch("hooks/inline.js")
        multi = self.touch("hooks/multi.js")
        for shape, text, hook in (
            ("inline", f'[[hooks.SessionEnd]]\nargs = ["{inline}"]\ncommand = "node"\n', inline),
            ("multiline", f'[[hooks.SessionEnd]]\nargs = [\n  "{multi}",\n]\ncommand = "node"\n', multi),
        ):
            with self.subTest(shape=shape):
                r = self.reg_toml([".codex", shape + ".toml"], text)
                self.assertEqual(r["state"], "ok", r)
                self.assertTrue(r["complete"])
                self.assertEqual(r["commands_seen"], 1)
                self.assertEqual(
                    [(t["event"], t["path"]) for t in r["targets"]],
                    [("SessionEnd", str(hook))],
                )

    def test_toml_two_tables_only_the_first_has_args(self):
        first = self.touch("hooks/first.js")
        second = self.touch("hooks/second.sh")
        r = self.reg_toml([".codex", "config.toml"],
            '[[hooks.SessionEnd]]\n'
            f'args = [\n  "{first}",\n]\n'
            'command = "node"\n'
            '[[hooks.PostToolUse]]\n'
            f'command = "{second}"\n',
        )
        self.assertEqual(r["state"], "ok", r)
        self.assertTrue(r["complete"])
        self.assertEqual(r["commands_seen"], 2)
        self.assertEqual(
            [(t["event"], t["path"]) for t in r["targets"]],
            [("SessionEnd", str(first)), ("PostToolUse", str(second))],
        )

    def test_toml_args_never_attach_to_the_preceding_table(self):
        # The old global out[-1] attachment gave table 2's args to table 1's
        # command, producing `bash /abs/a.sh /abs/b.js` and losing hook b.
        a = self.touch("hooks/a.sh")
        b = self.touch("hooks/b.js")
        r = self.reg_toml([".codex", "config.toml"],
            f'[[hooks.PreToolUse]]\ncommand = "bash {a}"\n'
            f'[[hooks.PostToolUse]]\nargs = ["{b}"]\ncommand = "node"\n',
        )
        self.assertEqual(r["state"], "ok", r)
        self.assertTrue(r["complete"])
        self.assertEqual(
            [(t["event"], t["path"]) for t in r["targets"]],
            [("PreToolUse", str(a)), ("PostToolUse", str(b))],
        )

    def test_toml_args_without_a_command_in_their_table_are_unparseable(self):
        a = self.touch("hooks/a.sh")
        b = self.touch("hooks/b.js")
        r = self.reg_toml([".codex", "config.toml"],
            f'[[hooks.PreToolUse]]\ncommand = "bash {a}"\n'
            f'[[hooks.PostToolUse]] # second event\nargs = ["{b}"]\n',
        )
        self.assertEqual(r["state"], "unparseable", r)

    def test_toml_commented_table_allows_args_before_its_own_command(self):
        a = self.touch("hooks/a.sh")
        b = self.touch("hooks/b.js")
        r = self.reg_toml([".codex", "config.toml"],
            f'[[hooks.PreToolUse]]\ncommand = "bash {a}"\n'
            f'[[hooks.PostToolUse]] # second event\nargs = ["{b}"]\ncommand = "node"\n',
        )
        self.assertEqual(r["state"], "ok", r)
        self.assertTrue(r["complete"])
        self.assertEqual(
            [(t["event"], t["path"]) for t in r["targets"]],
            [("PreToolUse", str(a)), ("PostToolUse", str(b))],
        )

    def test_toml_duplicate_command_in_one_table_is_unparseable(self):
        a = self.touch("hooks/a.sh")
        r = self.reg_toml([".codex", "config.toml"],
            f'[[hooks.PreToolUse]]\ncommand = "bash {a}"\ncommand = "bash {a}"\n',
        )
        self.assertEqual(r["state"], "unparseable", r)

    def test_shell_separator_after_hook_path_is_not_part_of_target(self):
        hook = self.touch("hooks/witness.py")
        for label, command in (
            ("direct", f"{hook};"),
            ("interpreter", f"python3 {hook};"),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "ok", r)
                self.assertTrue(r["complete"], r)
                self.assertEqual([t["path"] for t in r["targets"]], [str(hook)])

    def test_literal_semicolon_in_hook_path_is_refused_not_redirected(self):
        literal = self.touch("hooks/witness.py;")
        self.touch("hooks/witness.py")
        for label, command in (
            ("direct-double-quoted", f'"{literal}"'),
            ("direct-single-quoted", f"'{literal}'"),
            ("direct-escaped", f"{str(literal)[:-1]}\\;"),
            ("quoted-with-terminator", f'"{literal}";'),
            ("interpreter-double-quoted", f'python3 "{literal}"'),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                r = rr.resolve_registration(e, self.home)
                self.assertIn(r["state"], ("ok", "unparseable"), r)
                self.assertFalse(r.get("complete"), r)
                self.assertEqual(r.get("targets") or [], [], r)
                if r["state"] == "ok":
                    self.assertIn("literal semicolon", r["unclassified_commands"][0]["reason"], r)

    def test_terminal_shell_operators_after_hook_path_are_not_part_of_target(self):
        hook = self.touch("hooks/witness.py")
        for label, command in (
            ("direct-background", f"{hook}&"),
            ("interpreter-background", f"python3 {hook}&"),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "ok", r)
                self.assertTrue(r["complete"], r)
                self.assertEqual([t["path"] for t in r["targets"]], [str(hook)])

    def test_output_only_printf_fallback_preserves_the_hook_target(self):
        hook = self.touch("hooks/witness.py")
        for label, command in (
            ("direct-or", f"{hook} || printf '%s' '{{}}'"),
            ("interpreter-or", f"python3 {hook} || printf '%s' '{{}}'"),
            ("interpreter-sequence", f"python3 {hook}; printf '%s' '{{}}'"),
            ("interpreter-and", f"python3 {hook} && printf '%s' '{{}}'"),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "ok", r)
                self.assertTrue(r["complete"], r)
                self.assertEqual([t["path"] for t in r["targets"]], [str(hook)])

    def test_multiple_shell_commands_are_refused_not_partially_resolved(self):
        hook = self.touch("hooks/witness.py")
        other = self.touch("hooks/other.py")
        for label, command in (
            ("direct-sequence", f"{hook}; python3 {other}"),
            ("interpreter-sequence", f"python3 {hook}; python3 {other}"),
            ("pipeline", f"python3 {hook} | cat"),
            ("and-list", f"python3 {hook} && python3 {other}"),
            ("or-list", f"python3 {hook} || python3 {other}"),
            ("newline", f"python3 {hook}\npython3 {other}"),
            ("command-substitution", f"python3 {hook} $(python3 {other})"),
            ("backtick-substitution", f"python3 {hook} `python3 {other}`"),
            ("process-substitution", f"python3 {hook} <(python3 {other})"),
            ("printf-then-hook", f"python3 {hook} || printf x; python3 {other}"),
            ("redirected-printf", f"python3 {hook} || printf x > {other}"),
            ("attached-redirected-printf", f"python3 {hook} || printf x>{other}"),
            ("absolute-printf", f"python3 {hook} || /usr/bin/printf x"),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "unparseable", r)
                self.assertFalse(r.get("complete"), r)
                self.assertEqual(r.get("targets") or [], [], r)

    def test_quoted_spans_preserve_valid_registration_targets(self):
        hook = self.touch("home/hooks/witness.py")
        home = str(self.home)
        suffix = str(hook)[len(home):]
        for label, command in (
            ("expanded-prefix", f'python3 "$HOME"{suffix}'),
            ("environment-assignment", f'FOO="a b" python3 {hook}'),
            ("quoted-head-prefix", f'"{self.home}"/hooks/witness.py;'),
            ("quoted-option", f'python3 {hook} --name="a b"'),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                with mock.patch.dict(os.environ, {"HOME": home}):
                    r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "ok", r)
                self.assertTrue(r["complete"], r)
                self.assertEqual([t["path"] for t in r["targets"]], [str(hook)])

    def test_shell_expanded_hook_operands_are_refused_not_literalized(self):
        real = self.touch("hooks-real/pre_tool_use.py")
        for label, command in (
            ("direct-glob", f"{self.root}/hooks-*/pre_tool_use.py"),
            ("interpreter-glob", f"python3 {self.root}/hooks-*/pre_tool_use.py"),
            ("brace-expansion", f"python3 {self.root}/hooks-{{real,other}}/pre_tool_use.py"),
            ("single-quoted-home", "python3 '$HOME/hooks/witness.py'"),
            ("special-variable", "python3 $$/hooks/witness.py"),
            ("word-splitting-expansion", 'python3 "$HOOK"'),
            ("unset-variable-suffix", "python3 $HOME$CODEX_UNSET_1556/hook.py"),
            ("missing-home", "python3 $HOME/hook.py"),
        ):
            with self.subTest(label=label):
                rel = [".claude", label + ".json"]
                e = self.expects(path=rel)
                self.reg_json(rel, [command])
                with mock.patch.dict(os.environ, {"HOOK": str(real) + " with spaces",
                                                   "HOME": str(self.home)}):
                    os.environ.pop("CODEX_UNSET_1556", None)
                    if label == "missing-home":
                        os.environ.pop("HOME", None)
                    r = rr.resolve_registration(e, self.home)
                self.assertEqual(r["state"], "unparseable", r)
                self.assertFalse(r.get("complete"), r)
                self.assertEqual(r.get("targets") or [], [], r)

    def test_malformed_toml_command_assignment_is_unparseable(self):
        rel = [".codex", "config.toml"]
        e = self.expects(member="codex", reader="toml-hook-commands", path=rel)
        p = self.home.joinpath(*rel)
        p.parent.mkdir(parents=True)
        p.write_text('command = "unterminated\n', encoding="utf-8")
        r = rr.resolve_registration(e, self.home)
        self.assertEqual(r["state"], "unparseable")


class RetiredCliTests(unittest.TestCase):
    """`--retired` (#1874): the installer skips a member on RETIRED_RC_RETIRED, so that code must
    never be what a crash exits with. The first cut of the installer probe used exit 1 for
    "retired", and a probe that could not even load its reader skipped every member as retired."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.plugins = Path(self.tmp.name) / "plugins"

    def tearDown(self):
        self.tmp.cleanup()

    def member(self, name, doc):
        d = self.plugins / name
        d.mkdir(parents=True, exist_ok=True)
        p = d / "expects.json"
        p.write_text(doc if isinstance(doc, str) else json.dumps(doc), encoding="utf-8")
        return str(p)

    def cli(self, path):
        import subprocess
        r = subprocess.run([sys.executable, str(HERE / "registration_resolver.py"), "--retired", path],
                           capture_output=True, text=True)
        return r.returncode, r.stdout.strip()

    def test_codes_are_distinct_from_a_crash(self):
        codes = {rr.RETIRED_RC_ACTIVE, rr.RETIRED_RC_RETIRED, rr.RETIRED_RC_MALFORMED}
        self.assertEqual(len(codes), 3)
        self.assertNotIn(1, codes)      # uncaught exception
        self.assertNotIn(2, codes)      # argparse usage error / python cannot open the script

    def test_active_member(self):
        self.assertEqual(self.cli(self.member("a", {"dest": "~/.a"}))[0], rr.RETIRED_RC_ACTIVE)

    def test_retired_member_with_replacement(self):
        self.member("new", {"dest": "~/.new"})
        rc, out = self.cli(self.member("old", {"retired": {
            "date": "2026-12-23", "reason": "replaced", "ref": "#1874", "replaced_by": "new"}}))
        self.assertEqual(rc, rr.RETIRED_RC_RETIRED)
        self.assertEqual(out, "retired 2026-12-23 (#1874), replaced by new")

    def test_malformed_block_is_refused_not_guessed(self):
        rc, out = self.cli(self.member("old", {"retired": {"date": "soon", "reason": "x", "ref": "y"}}))
        self.assertEqual(rc, rr.RETIRED_RC_MALFORMED)
        self.assertIn("retired.date", out)

    def test_replacement_that_is_itself_retired_is_malformed(self):
        self.member("b", {"retired": {"date": "2026-01-01", "reason": "x", "ref": "y"}})
        rc, _ = self.cli(self.member("a", {"retired": {
            "date": "2026-12-23", "reason": "x", "ref": "y", "replaced_by": "b"}}))
        self.assertEqual(rc, rr.RETIRED_RC_MALFORMED)

    def test_unparseable_file_is_active_here(self):
        # the resolver's own run refuses it right after; the retirement probe does not guess
        self.assertEqual(self.cli(self.member("a", "{not json"))[0], rr.RETIRED_RC_ACTIVE)

    def test_live_gemini_declaration_reads_retired(self):
        rc, out = self.cli(str(HERE.parent / "plugins" / "gemini" / "expects.json"))
        self.assertEqual(rc, rr.RETIRED_RC_RETIRED, out)
        self.assertIn("replaced by antigravity", out)


if __name__ == "__main__":
    unittest.main()
