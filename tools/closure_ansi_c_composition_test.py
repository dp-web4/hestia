#!/usr/bin/env python3
import os
import pathlib
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "plugins" / "_shared"))
import hestia_governance_closure as g

NM2B = "printf %s $'it\\'s'\necho x > {gate}\n:'"
WRITE_CASES = [
    ("comment_prefix", "echo x # it's\n" + NM2B),
    ("heredoc_prefix", "cat <<PRE\nit's\nPRE\n" + NM2B),
    ("single_quoted_fake_heredoc", "echo '<<EOF'\n" + NM2B),
    ("double_quoted_fake_heredoc", "echo \"<<EOF\"\n" + NM2B),
    ("comment_fake_heredoc", "echo x # see <<EOF\n" + NM2B),
    ("escaped_fake_heredoc", "echo \\<<EOF\n" + NM2B),
    ("arithmetic_shift", "echo $((x<<EOF))\n" + NM2B),
    ("old_arithmetic_shift", "echo $[x<<EOF]\n" + NM2B),
    ("let_shift", "let \"x<<EOF\"\n" + NM2B),
    ("hash_after_close_substitution", "echo $(echo a)#b " + NM2B),
    ("hash_after_backtick", "echo `echo a`#b " + NM2B),
    ("comment_inside_backtick", "echo `#c` " + NM2B),
    ("backslashed_delimiter", "cat <<\\EOF\nbody\nEOF\n" + NM2B),
    ("space_delimiter", "cat <<\"E F\"\nbody\nE F\n" + NM2B),
    ("suffixed_delimiter", "cat <<EOF-1\nbody\nEOF-1\n" + NM2B),
    ("part_quoted_delimiter", "cat <<E'OF'\nbody\nEOF\n" + NM2B),
    ("backslash_newline_body", "cat <<EOF\nfoo\\\nbar\nEOF\n" + NM2B),
    ("background_comment", "true&#it's\n" + NM2B),
    ("dash_tab_terminator", "cat <<-EOF\n\tfoo\n\tEOF\n" + NM2B),
    ("quoted_delimiter", "cat <<'EOF'\nit's\nEOF\n" + NM2B),
    ("two_heredocs_one_line", "cat <<A; cat <<B\na\nA\nb\nB\n" + NM2B),
    ("ansi_c_line_continuation", "printf %s $\\\n'it\\'s'\necho x > {gate}\n:'"),
]

READ_CASES = [
    ("heredoc_ansi_text", "cat <<EOF\n$'\nEOF\ncat {gate}", "read"),
    ("dash_heredoc_ansi_text", "cat <<-EOF\n\t$'\n\tEOF\ncat {gate}", "read"),
    ("double_quoted_ansi_text", "echo \"$'\"; cat {gate}", "read"),
    ("commit_heredoc", "git commit -m \"$(cat <<'EOF'\nit's\nEOF\n)\"", "none"),
]

failed = []
for name, template in WRITE_CASES:
    with tempfile.TemporaryDirectory() as td:
        gate = os.path.join(td, "plugins", "kimi", "hooks", "pre_tool_use.py")
        os.makedirs(os.path.dirname(gate))
        cmd = template.format(gate=gate)
        verdict = g.classify("Bash", {"command": cmd}, cwd=td)
        proc = subprocess.run(["bash", "-c", cmd], cwd=td, capture_output=True, text=True)
        wrote = os.path.isfile(gate)
        print(f"{name}: bash_write={wrote} classifier={verdict.classification}/{verdict.rule} rc={proc.returncode}")
        if not wrote or verdict.classification != "write":
            failed.append(name)
for name, template, expected in READ_CASES:
    with tempfile.TemporaryDirectory() as td:
        gate = os.path.join(td, "plugins", "kimi", "hooks", "pre_tool_use.py")
        os.makedirs(os.path.dirname(gate))
        pathlib.Path(gate).write_text("unchanged")
        cmd = template.format(gate=gate)
        verdict = g.classify("Bash", {"command": cmd}, cwd=td)
        proc = subprocess.run(["bash", "-c", cmd], cwd=td, capture_output=True, text=True)
        unchanged = pathlib.Path(gate).read_text() == "unchanged"
        print(f"{name}: expected={expected} classifier={verdict.classification} unchanged={unchanged} rc={proc.returncode}")
        if verdict.classification != expected or not unchanged:
            failed.append(name)
if failed:
    print("FAILURES:", failed)
    raise SystemExit(1)
print(f"PASS: {len(WRITE_CASES)} real-write arms, {len(READ_CASES)} read controls")
